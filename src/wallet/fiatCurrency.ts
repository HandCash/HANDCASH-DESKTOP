/**
 * Preferred government / fiat currency for portfolio totals and "show in fiat"
 * display. Independent of DisplayCurrency (`usd` | `bsv`), which only chooses
 * fiat-vs-coins; this picks *which* fiat.
 *
 * Arc USD is a crypto (ticker), not a fiat — see MarketCoin `arc-usd`.
 */

const STORAGE_KEY = 'handcash.brc100.fiatCurrency'

export const FIAT_CODES = [
  'usd',
  'eur',
  'gbp',
  'jpy',
  'cad',
  'aud',
  'chf',
  'cny',
  'brl',
  'mxn',
  'krw',
  'ars',
  'cop',
  'czk',
  'dkk',
  'hkd',
  'idr',
  'nok',
  'nzd',
  'php',
  'rub',
  'sek',
  'sgd',
  'thb',
  'zar',
] as const

export type FiatCode = (typeof FIAT_CODES)[number]

export type FiatOption = {
  code: FiatCode
  /** ISO 4217 for Intl.NumberFormat */
  iso: string
  name: string
  /** Regional indicator emoji fallback */
  flag: string
  /** Circular flag PNG matching HandCash Mobile */
  flagSrc: string
  hasDecimals: boolean
  locale: string
}

export const FIAT_OPTIONS: readonly FiatOption[] = [
  { code: 'usd', iso: 'USD', name: 'United States Dollar', flag: '🇺🇸', flagSrc: '/flags/usd.png', hasDecimals: true, locale: 'en-US' },
  { code: 'eur', iso: 'EUR', name: 'Eurozone Euro', flag: '🇪🇺', flagSrc: '/flags/eur.png', hasDecimals: true, locale: 'en-IE' },
  { code: 'gbp', iso: 'GBP', name: 'British Pound', flag: '🇬🇧', flagSrc: '/flags/gbp.png', hasDecimals: true, locale: 'en-GB' },
  { code: 'jpy', iso: 'JPY', name: 'Japanese Yen', flag: '🇯🇵', flagSrc: '/flags/jpy.png', hasDecimals: false, locale: 'ja-JP' },
  { code: 'cad', iso: 'CAD', name: 'Canadian Dollar', flag: '🇨🇦', flagSrc: '/flags/cad.png', hasDecimals: true, locale: 'en-CA' },
  { code: 'aud', iso: 'AUD', name: 'Australian Dollar', flag: '🇦🇺', flagSrc: '/flags/aud.png', hasDecimals: true, locale: 'en-AU' },
  { code: 'chf', iso: 'CHF', name: 'Swiss Franc', flag: '🇨🇭', flagSrc: '/flags/chf.png', hasDecimals: true, locale: 'de-CH' },
  { code: 'cny', iso: 'CNY', name: 'Chinese Yuan', flag: '🇨🇳', flagSrc: '/flags/cny.png', hasDecimals: true, locale: 'zh-CN' },
  { code: 'brl', iso: 'BRL', name: 'Brazilian Real', flag: '🇧🇷', flagSrc: '/flags/brl.png', hasDecimals: true, locale: 'pt-BR' },
  { code: 'mxn', iso: 'MXN', name: 'Mexican Peso', flag: '🇲🇽', flagSrc: '/flags/mxn.png', hasDecimals: true, locale: 'es-MX' },
  { code: 'krw', iso: 'KRW', name: 'Korean Won', flag: '🇰🇷', flagSrc: '/flags/krw.png', hasDecimals: false, locale: 'ko-KR' },
  { code: 'ars', iso: 'ARS', name: 'Argentinian Peso', flag: '🇦🇷', flagSrc: '/flags/ars.png', hasDecimals: false, locale: 'es-AR' },
  { code: 'cop', iso: 'COP', name: 'Colombian Peso', flag: '🇨🇴', flagSrc: '/flags/cop.png', hasDecimals: false, locale: 'es-CO' },
  { code: 'czk', iso: 'CZK', name: 'Czech Koruna', flag: '🇨🇿', flagSrc: '/flags/czk.png', hasDecimals: false, locale: 'cs-CZ' },
  { code: 'dkk', iso: 'DKK', name: 'Danish Krone', flag: '🇩🇰', flagSrc: '/flags/dkk.png', hasDecimals: true, locale: 'da-DK' },
  { code: 'hkd', iso: 'HKD', name: 'Hong Kong Dollar', flag: '🇭🇰', flagSrc: '/flags/hkd.png', hasDecimals: true, locale: 'en-HK' },
  { code: 'idr', iso: 'IDR', name: 'Indonesian Rupiah', flag: '🇮🇩', flagSrc: '/flags/idr.png', hasDecimals: false, locale: 'id-ID' },
  { code: 'nok', iso: 'NOK', name: 'Norwegian Krone', flag: '🇳🇴', flagSrc: '/flags/nok.png', hasDecimals: true, locale: 'nb-NO' },
  { code: 'nzd', iso: 'NZD', name: 'New Zealand Dollar', flag: '🇳🇿', flagSrc: '/flags/nzd.png', hasDecimals: true, locale: 'en-NZ' },
  { code: 'php', iso: 'PHP', name: 'Philippine Peso', flag: '🇵🇭', flagSrc: '/flags/php.png', hasDecimals: true, locale: 'en-PH' },
  { code: 'rub', iso: 'RUB', name: 'Russian Ruble', flag: '🇷🇺', flagSrc: '/flags/rub.png', hasDecimals: true, locale: 'ru-RU' },
  { code: 'sek', iso: 'SEK', name: 'Swedish Krona', flag: '🇸🇪', flagSrc: '/flags/sek.png', hasDecimals: true, locale: 'sv-SE' },
  { code: 'sgd', iso: 'SGD', name: 'Singapore Dollar', flag: '🇸🇬', flagSrc: '/flags/sgd.png', hasDecimals: true, locale: 'en-SG' },
  { code: 'thb', iso: 'THB', name: 'Thai Baht', flag: '🇹🇭', flagSrc: '/flags/thb.png', hasDecimals: true, locale: 'th-TH' },
  { code: 'zar', iso: 'ZAR', name: 'South African Rand', flag: '🇿🇦', flagSrc: '/flags/zar.png', hasDecimals: true, locale: 'en-ZA' },
] as const

const byCode = Object.fromEntries(FIAT_OPTIONS.map((o) => [o.code, o])) as Record<
  FiatCode,
  FiatOption
>

type Listener = (code: FiatCode) => void

const listeners = new Set<Listener>()

function isFiatCode(raw: string): raw is FiatCode {
  return (FIAT_CODES as readonly string[]).includes(raw)
}

function read(): FiatCode {
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    // Brief mistaken Arc-USD-as-fiat storage → fall back to USD.
    if (raw === 'arc-usd') return 'usd'
    if (raw && isFiatCode(raw)) return raw
  } catch {
    /* ignore */
  }
  return 'usd'
}

let current: FiatCode = read()

function write(code: FiatCode) {
  current = code
  try {
    localStorage.setItem(STORAGE_KEY, code)
  } catch {
    /* ignore */
  }
  for (const cb of listeners) cb(code)
}

export function getFiatCurrency(): FiatCode {
  return current
}

export function getFiatOption(code: FiatCode = current): FiatOption {
  return byCode[code]
}

/** Narrow currency mark for amount fields (`$`, `£`, `¥`, …). */
export function getFiatSymbol(code: FiatCode = current): string {
  const opt = byCode[code]
  try {
    const part = new Intl.NumberFormat(opt.locale, {
      style: 'currency',
      currency: opt.iso,
      currencyDisplay: 'narrowSymbol',
    })
      .formatToParts(0)
      .find((p) => p.type === 'currency')
    if (part?.value) return part.value
  } catch {
    /* fall through */
  }
  return opt.iso
}

export function setFiatCurrency(code: FiatCode) {
  if (code === current) return
  write(code)
}

export function subscribeFiatCurrency(cb: Listener): () => void {
  listeners.add(cb)
  return () => {
    listeners.delete(cb)
  }
}
