import { useMemo } from 'react'
import { copyText } from '../wallet/clipboard'
import type { HandleIptView } from '../wallet/handleIpt'
import { buildIdentityCards, keyGroupRows } from '../wallet/identityCards'
import { HandCashMarkIcon } from './icons'

type Props = { identityKey: string; ownHandle: HandleIptView }

/** Scrollable deck of credit-card-shaped identity cards (naked key + own IPTs). */
export function IdentityCards({ identityKey, ownHandle }: Props) {
  const cards = useMemo(
    () => buildIdentityCards(identityKey, ownHandle),
    [identityKey, ownHandle],
  )
  return (
    <div className="id-deck" data-aeon-scope="identity-cards" aria-label="Identity cards">
      {cards.map((c) => (
        <button
          key={c.id}
          type="button"
          className="id-card"
          data-aeon-part="card"
          data-aeon-state={c.kind}
          data-own={c.own ? 'true' : 'false'}
          title={`Copy identity key\n${c.identityKey}`}
          onClick={() => void copyText(c.identityKey, { label: 'wallet key' })}
        >
          <span className="id-card-top">
            <span className="id-card-title">{c.title}</span>
            <span className="id-card-kind">{c.kind === 'key' ? 'KEY' : 'BRC-169'}</span>
          </span>
          <span className="id-card-chip" aria-hidden="true" />
          <span className="id-card-number mono">
            {keyGroupRows(c.groups).map((row, r) => (
              <span key={r} className="id-card-number-row">
                {row.map((g, i) => (
                  <span key={i}>{g}</span>
                ))}
              </span>
            ))}
          </span>
          <span className="id-card-bottom">
            <span className="id-card-holder">{c.holder}</span>
            {c.kind === 'handle' ? (
              <span className="id-card-mark id-card-mark-ipt" aria-hidden="true">
                <HandCashMarkIcon size={24} />
              </span>
            ) : (
              <span className="id-card-mark" aria-hidden="true" />
            )}
          </span>
        </button>
      ))}
    </div>
  )
}
