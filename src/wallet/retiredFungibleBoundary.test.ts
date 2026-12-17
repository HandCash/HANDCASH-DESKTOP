import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import {
  containsRetiredFungibleRequest,
  isRetiredFungibleBasket,
} from './retiredFungible'

const walletRoot = join(process.cwd(), 'src', 'wallet')

function productionTypeScript(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name)
    if (entry.isDirectory()) return productionTypeScript(path)
    if (
      !entry.name.endsWith('.ts') ||
      entry.name.endsWith('.test.ts') ||
      entry.name === 'retiredFungible.ts' ||
      entry.name === 'retiredFungible.testFixtures.ts'
    ) {
      return []
    }
    return [path]
  })
}

describe('retired fungible protocol boundary', () => {
  it('keeps obsolete protocol literals inside the quarantine module', () => {
    const violations = productionTypeScript(walletRoot).flatMap((path) => {
      const source = readFileSync(path, 'utf8')
      const rel = path.replace(`${process.cwd()}/`, '')
      // brc263Version.ts defines BRC-263 s5 flag 2 (BRC-175 offline bundle acceptance, unadvertised).
      const forbidden = rel === 'src/wallet/brc263Version.ts' ? /1sat-ft/i : /1sat-ft|BRC-175/i
      return forbidden.test(source) ? [rel] : []
    })
    expect(violations).toEqual([])
  })

  it('does not expose obsolete token APIs', () => {
    const violations = productionTypeScript(walletRoot).filter((path) =>
      /OnesatFt|listColour|sendColour|burnColour|settleLegacy/.test(readFileSync(path, 'utf8')),
    )
    expect(violations).toEqual([])
  })

  it('fails closed for historical basket, tag, and remittance shapes', () => {
    expect(isRetiredFungibleBasket('1sat-ft')).toBe(true)
    expect(
      containsRetiredFungibleRequest({
        outputs: [{ basket: '1sat-ft' }],
      }),
    ).toBe(true)
    expect(
      containsRetiredFungibleRequest({
        insertionRemittance: {
          basket: '1sat',
          customInstructions: JSON.stringify({ p: '1sat-ft' }),
        },
      }),
    ).toBe(true)
    expect(
      containsRetiredFungibleRequest({
        outputs: [{ basket: 'bsv21', tags: ['bsv21'] }],
      }),
    ).toBe(false)
  })
})
