#!/usr/bin/env node
// Generates App Store (iOS), Google Play (Android), and Desktop store screenshots
// from real HandCash Aeon UI captures in .alignity/renders-screens/.
// Outputs to docs/store-screenshots/{ios,android,desktop}/.
import { readFileSync, mkdirSync, writeFileSync } from 'node:fs'
import { resolve, join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'
import { chromium } from 'playwright'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const rendersDir = join(root, '.alignity/renders-screens')
const outRoot = join(root, 'docs/store-screenshots')
const markSvg = readFileSync(join(root, 'public/brand/handcash-mark-green.svg'), 'utf-8')
  .replace('<svg ', '<svg class="brand-mark" ')

function pngDataUri(filename) {
  const buf = readFileSync(join(rendersDir, filename))
  return 'data:image/png;base64,' + buf.toString('base64')
}

const SLIDES = [
  {
    id: '01-wallet',
    eyebrow: 'SELF-CUSTODIAL WALLET',
    headline: 'Your keys.<br>Instant payments.',
    subtitle: 'Track balances and real-time activity across BSV and multi-coin accounts.',
    mobileImg: 'screens--activity--dark--420.png',
    desktopImg: 'screens--activity--dark--1120.png',
    chips: ['Instant settlement', 'Multi-account vault', 'Sub-cent fees'],
    releaseCallout: false,
  },
  {
    id: '02-send',
    eyebrow: 'DIRECT PEER-TO-PEER',
    headline: 'Send to any<br>$handle.',
    subtitle: 'Pay friends in seconds with fresh BRC-42 keys and zero address copy-paste.',
    mobileImg: 'screens--send--dark--420.png',
    desktopImg: 'screens--send--dark--1120.png',
    chips: ['$handle payments', 'BRC-42 privacy', 'No intermediaries'],
    releaseCallout: false,
  },
  {
    id: '03-collectables',
    eyebrow: '1SAT ORDINALS · BRC-150',
    headline: 'Verified digital<br>collectables.',
    subtitle: 'Every item checked on-device with full cryptographic lineage and provenance.',
    mobileImg: 'screens--collectables--dark--420.png',
    desktopImg: 'screens--collectables--dark--1120.png',
    chips: ['On-device BRC-150', '1Sat Ordinals', 'Instant transfers'],
    releaseCallout: false,
  },
  {
    id: '04-swap',
    eyebrow: 'MULTI-CURRENCY',
    headline: 'Swap coins<br>in one tap.',
    subtitle: 'Move smoothly between BSV, BTC, LTC, and more without leaving your vault.',
    mobileImg: 'screens--swap--dark--420.png',
    desktopImg: 'screens--swap--dark--1120.png',
    chips: ['BSV · BTC · LTC', 'Live quotes', 'Self-custodial'],
    releaseCallout: false,
  },
  {
    id: '05-apps',
    eyebrow: 'BRC-100 OPEN PROTOCOL',
    headline: 'One wallet for<br>every app.',
    subtitle: 'Approve app permissions locally. Your keys never leave your device.',
    mobileImg: 'screens--apps--dark--420.png',
    desktopImg: 'screens--apps--dark--1120.png',
    chips: ['Local BRC-100 bridge', 'Granular permissions', 'Cross-device sync'],
    releaseCallout: true,
  },
]

const SHARED_CSS = `
* { box-sizing: border-box; margin: 0; padding: 0; }
:root {
  --bg: #050607;
  --surface: #0c0e11;
  --surface-raised: #14181e;
  --border: #232933;
  --text: #fafafa;
  --muted: #98a2b3;
  --accent: #57ff97;
  --accent-mid: #38cb7c;
  --accent-dim: rgba(87, 255, 151, 0.14);
  --grid-line: rgba(87, 255, 151, 0.042);
}
html, body {
  width: 100%;
  height: 100%;
  overflow: hidden;
  background: var(--bg);
  color: var(--text);
  font-family: 'Adwaita Sans', 'Noto Sans', 'Liberation Sans', system-ui, -apple-system, sans-serif;
  -webkit-font-smoothing: antialiased;
  text-rendering: geometricPrecision;
}
.canvas {
  position: relative;
  width: 100%;
  height: 100%;
  overflow: hidden;
  background:
    radial-gradient(ellipse 85% 48% at 50% -6%, rgba(87, 255, 151, 0.16), transparent 68%),
    radial-gradient(ellipse 65% 40% at 85% 95%, rgba(56, 203, 124, 0.09), transparent 70%),
    linear-gradient(180deg, #070a0d 0%, #050607 55%, #070b09 100%);
}
.grid-bg {
  position: absolute;
  inset: 0;
  background-image:
    linear-gradient(to right, var(--grid-line) 1px, transparent 1px),
    linear-gradient(to bottom, var(--grid-line) 1px, transparent 1px);
  background-size: 40px 40px;
  mask-image: radial-gradient(ellipse 90% 80% at 50% 35%, #000 35%, transparent 92%);
  pointer-events: none;
}
.brand-lockup {
  display: inline-flex;
  align-items: center;
  gap: 9px;
}
.brand-mark {
  width: 24px;
  height: 24px;
  color: var(--accent);
  flex-shrink: 0;
}
.brand-word {
  font-size: 13px;
  font-weight: 800;
  letter-spacing: 0.22em;
  color: var(--text);
}
.eyebrow {
  font-family: 'JetBrainsMono Nerd Font', 'Liberation Mono', monospace;
  font-size: 11px;
  font-weight: 700;
  letter-spacing: 0.16em;
  color: var(--accent);
  text-transform: uppercase;
}
.release-pill {
  display: inline-flex;
  align-items: center;
  gap: 9px;
  padding: 9px 18px;
  border-radius: 999px;
  background: linear-gradient(180deg, rgba(20, 36, 26, 0.94) 0%, rgba(11, 20, 15, 0.96) 100%);
  border: 1.5px solid rgba(87, 255, 151, 0.58);
  box-shadow: 0 0 24px rgba(87, 255, 151, 0.18), inset 0 1px 0 rgba(255, 255, 255, 0.08);
  white-space: nowrap;
}
.release-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--accent);
  box-shadow: 0 0 10px var(--accent);
  flex-shrink: 0;
}
.release-text {
  font-size: 14px;
  font-weight: 700;
  letter-spacing: 0.015em;
  color: #f4fff8;
}
`

function renderMobileHtml(platform, slide) {
  const isIos = platform === 'ios'
  const W = isIos ? 430 : 540
  const H = isIos ? 932 : 960
  const screenW = isIos ? 296 : 306
  const screenH = Math.round(screenW * (820 / 420))
  const imgUri = pngDataUri(slide.mobileImg)

  return `<!doctype html><html><head><meta charset="utf-8"><style>
${SHARED_CSS}
.canvas {
  width: ${W}px;
  height: ${H}px;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: space-between;
  padding: ${isIos ? '34px 28px 26px' : '32px 44px 24px'};
}
.header {
  position: relative;
  z-index: 2;
  width: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
  gap: ${slide.releaseCallout ? (isIos ? '10px' : '9px') : '11px'};
}
.headline {
  font-size: ${isIos ? (slide.releaseCallout ? '36px' : '39px') : (slide.releaseCallout ? '40px' : '43px')};
  font-weight: 800;
  line-height: 1.07;
  letter-spacing: -0.03em;
  color: var(--text);
}
.subtitle {
  font-size: ${isIos ? '14.5px' : '15.5px'};
  line-height: 1.42;
  color: var(--muted);
  max-width: ${isIos ? '348px' : '420px'};
}
.release-pill {
  margin-top: 4px;
  padding: ${isIos ? '8px 18px' : '9px 20px'};
}
.release-text {
  font-size: ${isIos ? '14px' : '15px'};
}
.device-wrap {
  position: relative;
  z-index: 2;
  display: flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}
.device-glow {
  position: absolute;
  width: ${screenW + 60}px;
  height: ${Math.round(screenH * 0.65)}px;
  border-radius: 50%;
  background: radial-gradient(circle, rgba(87, 255, 151, 0.18) 0%, transparent 70%);
  filter: blur(22px);
  z-index: 0;
}
.device-frame {
  position: relative;
  z-index: 1;
  padding: ${isIos ? '11px' : '9px'};
  border-radius: ${isIos ? '44px' : '32px'};
  background: linear-gradient(160deg, #2a313b 0%, #14181e 48%, #0d1014 100%);
  border: 1.5px solid rgba(255, 255, 255, 0.16);
  box-shadow:
    0 28px 64px rgba(0, 0, 0, 0.72),
    0 0 0 1px rgba(0, 0, 0, 0.8),
    inset 0 1px 1px rgba(255, 255, 255, 0.22);
}
.screen-clip {
  position: relative;
  width: ${screenW}px;
  height: ${screenH}px;
  border-radius: ${isIos ? '34px' : '24px'};
  overflow: hidden;
  background: #0c0e11;
}
.screen-clip img {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: cover;
  object-position: top center;
}
.ios-island {
  position: absolute;
  top: 9px;
  left: 50%;
  transform: translateX(-50%);
  width: 78px;
  height: 20px;
  border-radius: 999px;
  background: #040506;
  border: 1px solid rgba(255, 255, 255, 0.06);
  z-index: 4;
}
.ios-home {
  position: absolute;
  bottom: 7px;
  left: 50%;
  transform: translateX(-50%);
  width: 102px;
  height: 4px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.34);
  z-index: 4;
}
.android-cam {
  position: absolute;
  top: 10px;
  left: 50%;
  transform: translateX(-50%);
  width: 11px;
  height: 11px;
  border-radius: 50%;
  background: #040506;
  border: 1.5px solid rgba(255, 255, 255, 0.14);
  z-index: 4;
}
.android-bar {
  position: absolute;
  bottom: 7px;
  left: 50%;
  transform: translateX(-50%);
  width: 84px;
  height: 3.5px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.28);
  z-index: 4;
}
</style></head><body>
<div class="canvas">
  <div class="grid-bg"></div>
  <div class="header">
    <div class="brand-lockup">${markSvg}<span class="brand-word">HANDCASH</span></div>
    <div class="eyebrow">${slide.eyebrow}</div>
    <h1 class="headline">${slide.headline}</h1>
    <p class="subtitle">${slide.subtitle}</p>
    ${slide.releaseCallout ? `<div class="release-pill"><span class="release-dot"></span><span class="release-text">Available December 22nd</span></div>` : ''}
  </div>
  <div class="device-wrap">
    <div class="device-glow"></div>
    <div class="device-frame">
      <div class="screen-clip">
        ${isIos ? '<div class="ios-island"></div>' : '<div class="android-cam"></div>'}
        <img src="${imgUri}" alt="HandCash UI">
        ${isIos ? '<div class="ios-home"></div>' : '<div class="android-bar"></div>'}
      </div>
    </div>
  </div>
</div>
</body></html>`
}

function renderDesktopHtml(slide) {
  const W = 1280
  const H = 800
  const winW = 756
  const winH = Math.round(winW * (820 / 1120))
  const imgUri = pngDataUri(slide.desktopImg)

  return `<!doctype html><html><head><meta charset="utf-8"><style>
${SHARED_CSS}
.canvas {
  width: ${W}px;
  height: ${H}px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 52px 54px;
  gap: 44px;
  background:
    radial-gradient(ellipse 60% 70% at 18% 22%, rgba(87, 255, 151, 0.14), transparent 68%),
    radial-gradient(ellipse 55% 65% at 80% 78%, rgba(56, 203, 124, 0.10), transparent 72%),
    linear-gradient(135deg, #06090c 0%, #050607 52%, #070c09 100%);
}
.left-col {
  position: relative;
  z-index: 2;
  width: 372px;
  flex-shrink: 0;
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 16px;
}
.brand-mark { width: 28px; height: 28px; }
.brand-word { font-size: 14px; }
.headline {
  font-size: 46px;
  font-weight: 800;
  line-height: 1.06;
  letter-spacing: -0.032em;
  color: var(--text);
}
.subtitle {
  font-size: 16.5px;
  line-height: 1.5;
  color: var(--muted);
}
.chips {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 4px;
}
.chip {
  padding: 6px 12px;
  border-radius: 999px;
  font-size: 12px;
  font-weight: 600;
  color: #d6e2ec;
  background: rgba(20, 24, 30, 0.9);
  border: 1px solid var(--border);
}
.release-pill {
  margin-top: 10px;
  padding: 11px 20px;
}
.release-text {
  font-size: 15px;
}
.window-wrap {
  position: relative;
  z-index: 2;
  flex-shrink: 0;
}
.window-glow {
  position: absolute;
  inset: -26px;
  border-radius: 28px;
  background: radial-gradient(ellipse at 50% 45%, rgba(87, 255, 151, 0.15) 0%, transparent 72%);
  filter: blur(24px);
  z-index: 0;
}
.window-frame {
  position: relative;
  z-index: 1;
  width: ${winW}px;
  border-radius: 16px;
  overflow: hidden;
  background: #0c0e11;
  border: 1.5px solid rgba(255, 255, 255, 0.14);
  box-shadow:
    0 32px 80px rgba(0, 0, 0, 0.78),
    0 0 0 1px rgba(0, 0, 0, 0.7),
    inset 0 1px 0 rgba(255, 255, 255, 0.14);
}
.titlebar {
  height: 30px;
  padding: 0 14px;
  background: #11151b;
  border-bottom: 1px solid rgba(255, 255, 255, 0.08);
  display: flex;
  align-items: center;
  justify-content: space-between;
}
.traffic-lights {
  display: flex;
  align-items: center;
  gap: 7px;
}
.tl { width: 10px; height: 10px; border-radius: 50%; }
.tl-r { background: #ff5f57; }
.tl-y { background: #febc2e; }
.tl-g { background: #28c840; }
.title-text {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--muted);
  letter-spacing: 0.02em;
}
.screen-box {
  width: ${winW}px;
  height: ${winH}px;
  background: #0c0e11;
  overflow: hidden;
}
.screen-box img {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: cover;
  object-position: top center;
}
</style></head><body>
<div class="canvas">
  <div class="grid-bg"></div>
  <div class="left-col">
    <div class="brand-lockup">${markSvg}<span class="brand-word">HANDCASH</span></div>
    <div class="eyebrow">${slide.eyebrow}</div>
    <h1 class="headline">${slide.headline}</h1>
    <p class="subtitle">${slide.subtitle}</p>
    <div class="chips">
      ${slide.chips.map(c => `<span class="chip">${c}</span>`).join('')}
    </div>
    ${slide.releaseCallout ? `<div class="release-pill"><span class="release-dot"></span><span class="release-text">Available December 22nd</span></div>` : ''}
  </div>
  <div class="window-wrap">
    <div class="window-glow"></div>
    <div class="window-frame">
      <div class="titlebar">
        <div class="traffic-lights"><span class="tl tl-r"></span><span class="tl tl-y"></span><span class="tl tl-g"></span></div>
        <div class="title-text">HandCash Desktop</div>
        <div style="width:44px;"></div>
      </div>
      <div class="screen-box"><img src="${imgUri}" alt="HandCash Desktop UI"></div>
    </div>
  </div>
</div>
</body></html>`
}

const PLATFORMS = [
  { name: 'ios', width: 430, height: 932, dpr: 3, render: (s) => renderMobileHtml('ios', s) },
  { name: 'android', width: 540, height: 960, dpr: 2, render: (s) => renderMobileHtml('android', s) },
  { name: 'desktop', width: 1280, height: 800, dpr: 2, render: (s) => renderDesktopHtml(s) },
]

const browser = await chromium.launch()
try {
  for (const plat of PLATFORMS) {
    const platDir = join(outRoot, plat.name)
    mkdirSync(platDir, { recursive: true })
    const context = await browser.newContext({
      viewport: { width: plat.width, height: plat.height },
      deviceScaleFactor: plat.dpr,
    })
    const page = await context.newPage()
    for (const slide of SLIDES) {
      await page.setContent(plat.render(slide), { waitUntil: 'load' })
      const outPath = join(platDir, `${slide.id}.png`)
      await page.screenshot({ path: outPath })
      console.log(`[${plat.name}] ${slide.id}.png (${plat.width * plat.dpr}x${plat.height * plat.dpr})`)
    }
    await context.close()
  }
} finally {
  await browser.close()
}
console.log(`Done! Generated ${PLATFORMS.length * SLIDES.length} store screenshots in ${outRoot}`)
