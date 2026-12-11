/**
 * BRC-263: Wallet Version Strings with Capability Flags.
 *
 * Format: `[vendor]-[major].[minor].[patch]` or `[vendor]-[major].[minor].[patch]~[flags]`
 * within BRC-100's 7-30 UTF-8 byte bound.
 */

export const BRC263_ALPHABET =
  'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_'
export const BRC263_MIN_BYTES = 7
export const BRC263_MAX_BYTES = 30
export const BRC263_REGISTRY_LIMIT = 48

/** BRC-263 Section 5 registered capability flag indexes. */
export const BRC263_FLAGS = {
  /** Flag 0: BRC-207 1Color wallet module, capability revision 4. */
  BRC207_COLOR_V4: 0,
  /** Flag 1: BRC-207 default attested admission profile, all four trust modes, revision 1. */
  BRC207_COLOR_ATTESTED_V1: 1,
  /** Flag 2: BRC-175 offline bundle acceptance, revision 2. */
  BRC175_OFFLINE_V2: 2,
  /** Flag 3: BRC-177 noSend expiry, batches and never, revision 2. */
  BRC177_NOSEND_V2: 3,
} as const

export const BRC263_ASSIGNED_FLAGS: ReadonlySet<number> = new Set<number>([
  BRC263_FLAGS.BRC207_COLOR_V4,
  BRC263_FLAGS.BRC207_COLOR_ATTESTED_V1,
  BRC263_FLAGS.BRC175_OFFLINE_V2,
  BRC263_FLAGS.BRC177_NOSEND_V2,
])

const BRC263_VERSION_RE =
  /^([a-z0-9]{1,12})-((?:0|[1-9][0-9]*)[.](?:0|[1-9][0-9]*)[.](?:0|[1-9][0-9]*))(?:~([A-Za-z0-9_-]+))?$/

const BRC263_SEMVER_RE =
  /^(?:0|[1-9][0-9]*)[.](?:0|[1-9][0-9]*)[.](?:0|[1-9][0-9]*)$/

const textEncoder = new TextEncoder()

export type ParsedBrc263Version =
  | null
  | { readonly legacy: true; readonly flags: null }
  | {
      readonly legacy: false
      readonly vendor: string
      readonly semver: string
      /** All decoded flag bit indexes (including unregistered bits). */
      readonly flags: ReadonlySet<number>
      /** Only flags assigned in BRC-263 Section 5 (0..47). */
      readonly registeredFlags: ReadonlySet<number>
    }

export function encodeBrc263Flags(
  indexes: Iterable<number>,
  options?: { allowUnassignedInRegistryRange?: boolean },
): string {
  const allowUnassigned = options?.allowUnassignedInRegistryRange === true
  const digits: number[] = []
  for (const i of indexes) {
    if (
      !Number.isInteger(i) ||
      i < 0 ||
      i >= BRC263_REGISTRY_LIMIT ||
      (!allowUnassigned && !BRC263_ASSIGNED_FLAGS.has(i))
    ) {
      throw new RangeError(`BRC-263 flag ${i} is unregistered`)
    }
    const pos = Math.floor(i / 6)
    while (digits.length <= pos) digits.push(0)
    digits[pos] |= 1 << (i % 6)
  }
  while (digits.length > 0 && digits[digits.length - 1] === 0) digits.pop()
  return digits.map((d) => BRC263_ALPHABET[d]).join('')
}

export function formatBrc263Version(
  vendor: string,
  semver: string,
  flagIndexes: Iterable<number> = [],
): string {
  const flags = encodeBrc263Flags(flagIndexes)
  const version = flags === '' ? `${vendor}-${semver}` : `${vendor}-${semver}~${flags}`
  const parsed = parseBrc263Version(version)
  if (parsed === null || parsed.flags === null) {
    throw new RangeError(`not a BRC-263 string: ${version}`)
  }
  return version
}

export function parseBrc263Version(version: string): ParsedBrc263Version {
  const bytes = textEncoder.encode(version).length
  if (bytes < BRC263_MIN_BYTES || bytes > BRC263_MAX_BYTES) return null
  const match = BRC263_VERSION_RE.exec(version)
  if (match === null || match[2].length > 8) {
    return { legacy: true, flags: null }
  }
  const flags = new Set<number>()
  const registeredFlags = new Set<number>()
  const digits = match[3] ?? ''
  for (let pos = 0; pos < digits.length; pos++) {
    const d = BRC263_ALPHABET.indexOf(digits[pos])
    for (let bit = 0; bit < 6; bit++) {
      if ((d >> bit) & 1) {
        const idx = pos * 6 + bit
        flags.add(idx)
        if (idx < BRC263_REGISTRY_LIMIT && BRC263_ASSIGNED_FLAGS.has(idx)) {
          registeredFlags.add(idx)
        }
      }
    }
  }
  return {
    legacy: false,
    vendor: match[1],
    semver: match[2],
    flags,
    registeredFlags,
  }
}

/**
 * Format HandCash's BRC-263 version string from an app semver (e.g. `1.3.724`).
 * HandCash does not yet implement BRC-207, BRC-175 rev 2, or BRC-177 rev 2
 * (`batches` + `never`), so no capability flags are advertised and `~` is omitted.
 */
export function formatHandCashBrc263Version(
  rawSemver: string,
  flagIndexes: Iterable<number> = [],
): string {
  const base = rawSemver.trim().split(/[-+;~ ]/)[0] ?? ''
  const semver =
    base.length >= 5 && base.length <= 8 && BRC263_SEMVER_RE.test(base)
      ? base
      : '1.0.0'
  return formatBrc263Version('handcash', semver, flagIndexes)
}
