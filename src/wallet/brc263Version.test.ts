import { describe, expect, it } from 'vitest'
import {
  BRC263_FLAGS,
  encodeBrc263Flags,
  formatBrc263Version,
  formatHandCashBrc263Version,
  parseBrc263Version,
} from './brc263Version'

describe('BRC-263 wallet version strings with capability flags', () => {
  it('matches all 23 conformance table cases from BRC-263', () => {
    const parse = (v: string) => parseBrc263Version(v)

    const c0 = parse('example-1.2.3')
    expect(c0 && !c0.legacy ? { vendor: c0.vendor, semver: c0.semver, flags: [...c0.flags], reg: [...c0.registeredFlags] } : c0).toEqual({
      vendor: 'example',
      semver: '1.2.3',
      flags: [],
      reg: [],
    })

    const c1 = parse('example-1.2.3~B')
    expect(c1 && !c1.legacy ? [...c1.registeredFlags] : null).toEqual([0])

    const c2 = parse('example-1.2.3~I')
    expect(c2 && !c2.legacy ? [...c2.registeredFlags] : null).toEqual([3])

    const c3 = parse('example-1.2.3~F')
    expect(c3 && !c3.legacy ? [...c3.registeredFlags] : null).toEqual([0, 2])

    const c4 = parse('example-1.2.3~P')
    expect(c4 && !c4.legacy ? [...c4.registeredFlags] : null).toEqual([0, 1, 2, 3])

    const c5 = parse('example-1.2.3~PAA')
    expect(c5 && !c5.legacy ? [...c5.registeredFlags] : null).toEqual([0, 1, 2, 3])

    const c6 = parse('example-1.2.3~AB')
    expect(c6 && !c6.legacy ? { raw: [...c6.flags], reg: [...c6.registeredFlags] } : null).toEqual({
      raw: [6],
      reg: [],
    })

    const c7 = parse('example-1.2.3~7B')
    expect(c7 && !c7.legacy ? { raw: [...c7.flags], reg: [...c7.registeredFlags] } : null).toEqual({
      raw: [0, 1, 3, 4, 5, 6],
      reg: [0, 1, 3],
    })

    const c8 = parse('abcdefghijkl-10.20.30~________')
    expect(c8 && !c8.legacy ? { rawLen: c8.flags.size, reg: [...c8.registeredFlags] } : null).toEqual({
      rawLen: 48,
      reg: [0, 1, 2, 3],
    })

    const c9 = parse('x-1.0.0~AAAAAAAAB')
    expect(c9 && !c9.legacy ? { raw: [...c9.flags], reg: [...c9.registeredFlags] } : null).toEqual({
      raw: [48],
      reg: [],
    })

    const legacyCases = [
      'wallet-brc100-1.0.0',
      'abcdefghijklm-1.0.0~P',
      'Example-1.2.3~P',
      'example-01.2.3~P',
      'example-100.200.300~P',
      'example-1.2.3-beta',
      'example-1.2.3~',
      'example-1.2.3~e.',
      'example-1.2.3~P~B',
      'example-1.2.3+P',
      'example-1.2.3; brc212=P;',
      '1.0.0.0',
    ]
    for (const v of legacyCases) {
      expect(parse(v), v).toEqual({ legacy: true, flags: null })
    }

    // Outside BRC-100 7-30 byte bound
    expect(parse('abcdefghijkl-10.20.30~_________')).toBeNull()
    expect(parse('a-1.0')).toBeNull()
  })

  it('formats conforming versions, rejects unregistered flags, and omits tilde when empty', () => {
    expect(formatBrc263Version('example', '1.2.3')).toBe('example-1.2.3')
    expect(formatBrc263Version('example', '1.2.3', [BRC263_FLAGS.BRC207_COLOR_V4])).toBe('example-1.2.3~B')
    expect(formatBrc263Version('example', '1.2.3', [BRC263_FLAGS.BRC177_NOSEND_V2])).toBe('example-1.2.3~I')
    expect(formatBrc263Version('example', '1.2.3', [0, 2])).toBe('example-1.2.3~F')
    expect(formatBrc263Version('example', '1.2.3', [0, 1, 2, 3])).toBe('example-1.2.3~P')
    expect(encodeBrc263Flags(Array.from({ length: 48 }, (_, i) => i), { allowUnassignedInRegistryRange: true })).toBe(
      '________',
    )
    expect(() => formatBrc263Version('handcash', '1.3.724', [4])).toThrow(RangeError)
    expect(() => formatBrc263Version('handcash', '1.3.724', [48])).toThrow(RangeError)
    expect(formatHandCashBrc263Version('1.3.724')).toBe('handcash-1.3.724')
    expect(formatHandCashBrc263Version('1.3.724-beta.1')).toBe('handcash-1.3.724')
    expect(formatHandCashBrc263Version('100.200.300')).toBe('handcash-1.0.0')
  })
})
